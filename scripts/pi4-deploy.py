#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Write a GPT image to an already selected, unmounted destination."""

import argparse
import io
import os
import stat
import struct
import zlib


SECTOR = 512
CHUNK = 4 * 1024 * 1024


def read_at(stream, offset, length):
    stream.seek(offset)
    data = stream.read(length)
    if len(data) != length:
        raise ValueError(f"short read at {offset}: {len(data)} != {length}")
    return data


def write_at(stream, offset, data):
    stream.seek(offset)
    if stream.write(data) != len(data):
        raise ValueError(f"short write at {offset}")


def header_crc(header):
    struct.pack_into("<I", header, 16, 0)
    size = struct.unpack_from("<I", header, 12)[0]
    struct.pack_into("<I", header, 16, zlib.crc32(header[:size]))


def read_header(image, lba):
    header = bytearray(read_at(image, lba * SECTOR, SECTOR))
    signature, revision, size, crc, reserved = struct.unpack_from("<8sIIII", header)
    if signature != b"EFI PART" or revision != 0x10000 or not 92 <= size <= SECTOR or reserved:
        raise ValueError("invalid GPT header")
    header_crc(header)
    if struct.unpack_from("<I", header, 16)[0] != crc:
        raise ValueError("GPT header CRC mismatch")
    return header


def layout(image, target_size):
    size = image.seek(0, os.SEEK_END)
    if size < 68 * SECTOR or size % SECTOR or target_size < size or target_size % SECTOR:
        raise ValueError("invalid image or destination size")
    mbr = bytearray(read_at(image, 0, SECTOR))
    if (mbr[510:512] != b"\x55\xaa" or mbr[450] != 0xee
            or struct.unpack_from("<I", mbr, 454)[0] != 1
            or any(mbr[462:510])):
        raise ValueError("invalid protective MBR")
    primary = read_header(image, 1)
    current, old_last, first, last = struct.unpack_from("<QQQQ", primary, 24)
    table, count, entry_size, crc = struct.unpack_from("<QIII", primary, 72)
    if current != 1 or old_last != size // SECTOR - 1 or not 1 <= count <= 256 or entry_size != 128:
        raise ValueError("invalid GPT geometry")
    table_bytes = count * entry_size
    table_sectors = (table_bytes + SECTOR - 1) // SECTOR
    if table < 2 or first < table + table_sectors or first > last or last >= old_last - table_sectors:
        raise ValueError("GPT metadata overlaps usable sectors")
    entries = read_at(image, table * SECTOR, table_bytes)
    if zlib.crc32(entries) != crc:
        raise ValueError("GPT array CRC mismatch")
    backup = read_header(image, old_last)
    if (struct.unpack_from("<QQ", backup, 24) != (old_last, 1)
            or backup[40:72] != primary[40:72] or backup[80:92] != primary[80:92]
            or struct.unpack_from("<Q", backup, 72)[0] != old_last - table_sectors
            or read_at(image, (old_last - table_sectors) * SECTOR, table_bytes) != entries):
        raise ValueError("GPT backup mismatch")
    ranges = []
    for offset in range(0, table_bytes, entry_size):
        entry = entries[offset:offset + entry_size]
        if entry[:16] == bytes(16):
            continue
        begin, end = struct.unpack_from("<QQ", entry, 32)
        if not first <= begin <= end <= last:
            raise ValueError("partition outside usable sectors")
        entry[56:128].decode("utf-16le")
        ranges.append((begin, end))
    ranges.sort()
    if any(left[1] >= right[0] for left, right in zip(ranges, ranges[1:])):
        raise ValueError("overlapping partitions")

    new_last = target_size // SECTOR - 1
    new_table = new_last - table_sectors
    struct.pack_into("<I", mbr, 458, min(new_last, 0xffffffff))
    struct.pack_into("<Q", primary, 32, new_last)
    struct.pack_into("<Q", primary, 48, new_table - 1)
    header_crc(primary)
    struct.pack_into("<Q", backup, 24, new_last)
    struct.pack_into("<Q", backup, 48, new_table - 1)
    struct.pack_into("<Q", backup, 72, new_table)
    header_crc(backup)
    patches = [(0, mbr), (SECTOR, primary),
               (new_table * SECTOR, entries.ljust(table_sectors * SECTOR, b"\0")),
               (new_last * SECTOR, backup)]
    return size, patches


def verify(image, destination, size, patches):
    # Compare every source-image byte, with only the declared GPT updates overlaid.
    # This also handles a destination only one sector larger than the image.
    for offset in range(0, size, CHUNK):
        expected = bytearray(read_at(image, offset, min(CHUNK, size - offset)))
        for start, data in patches:
            lo, hi = max(start, offset), min(start + len(data), offset + len(expected))
            if lo < hi:
                expected[lo - offset:hi - offset] = data[lo - start:hi - start]
        if read_at(destination, offset, len(expected)) != expected:
            raise ValueError(f"image read-back mismatch at {offset}")
    for offset, data in patches:
        if read_at(destination, offset, len(data)) != data:
            raise ValueError(f"GPT read-back mismatch at {offset}")


def deploy(image, destination, verify_only=False):
    target_size = destination.seek(0, os.SEEK_END)
    size, patches = layout(image, target_size)
    if not verify_only:
        for offset in range(0, size, CHUNK):
            write_at(destination, offset, read_at(image, offset, min(CHUNK, size - offset)))
        # Publish the relocated backup before the primary that refers to it.
        for offset, data in reversed(patches):
            write_at(destination, offset, data)
        destination.flush()
        if hasattr(destination, "fileno"):
            # BytesIO is used by the regular-file-independent unit tests.
            try:
                fd = destination.fileno()
            except io.UnsupportedOperation:
                fd = None
            if fd is not None:
                os.fsync(fd)
    verify(image, destination, size, patches)
    return size, target_size


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify-only", action="store_true")
    parser.add_argument("image")
    parser.add_argument("destination")
    args = parser.parse_args()
    with open(args.image, "rb") as image, open(
            args.destination, "rb" if args.verify_only else "r+b", buffering=0) as destination:
        source_stat, target_stat = os.fstat(image.fileno()), os.fstat(destination.fileno())
        if not stat.S_ISREG(source_stat.st_mode):
            raise ValueError("source must be a regular image")
        if not (stat.S_ISREG(target_stat.st_mode) or stat.S_ISBLK(target_stat.st_mode)):
            raise ValueError("destination must be a regular file or block device")
        if (source_stat.st_dev, source_stat.st_ino) == (target_stat.st_dev, target_stat.st_ino):
            raise ValueError("source and destination are the same file")
        size, target_size = deploy(image, destination, args.verify_only)
    print(f"pi4-deploy: verified {size} image bytes with relocated GPT; "
          f"device={target_size} backup_lba={target_size // SECTOR - 1}")


if __name__ == "__main__":
    main()
