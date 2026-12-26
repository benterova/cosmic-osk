#!/usr/bin/env python3
"""Put the weights of the network for swiped words in the order in which src/encoder.rs reads them, see README.md.
Usage: python3 -I make-net.py swipe_encoder.bin swipe.net

Only 32 bit floats, one matrix after the other. Those that are multiplied by every point are in strips of eight outputs."""
import array
import struct
import sys

data = open(sys.argv[1], "rb").read()
magic, _, count = struct.unpack_from("<4sii", data)
assert magic == b"SWEN"
at, parts = 12, {}
for _ in range(count):
    length, = struct.unpack_from("<i", data, at)
    name = data[at + 4:at + 4 + length].decode()
    at += 4 + length
    dims, = struct.unpack_from("<i", data, at)
    shape = struct.unpack_from(f"<{dims}i", data, at + 4)
    at += 4 + 4 * dims
    size = 1
    for n in shape:
        size *= n
    parts[name] = shape, struct.unpack_from(f"<{size}f", data, at)
    at += 4 * size
assert at == len(data)
out = array.array("f")


def strips(name, order=lambda row: row):
    shape, values = parts[name + ".w"]
    width = len(values) // shape[0]
    rows = [order(values[n * width:][:width]) for n in range(shape[0])]
    for n in range(0, len(rows), 8):
        for column in zip(*rows[n:n + 8]):
            out.extend(column)
    out.extend(parts[name + ".b"][1])


def plain(name):
    out.extend(parts[name][1])


def turned(name):  # rows become columns
    shape, values = parts[name + ".w"]
    width = len(values) // shape[0]
    for n in range(width):
        out.extend(values[n::width])
    out.extend(parts[name + ".b"][1])


plain("savgol")
strips("stem")
for block in range(5):
    turned(f"b{block}.dw")
    strips(f"b{block}.pw1")
    plain(f"b{block}.grn.g")
    plain(f"b{block}.grn.b")
    strips(f"b{block}.pw2")
    strips(f"b{block}.se1")
    strips(f"b{block}.se2")
strips("adapter", lambda row: row[0::2] + row[1::2])  # first point, then second point
strips("coeff")
plain("gate.w")
plain("gate.b")
if sys.byteorder == "big":
    out.byteswap()
open(sys.argv[2], "wb").write(out.tobytes())
