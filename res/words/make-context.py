#!/usr/bin/env python3
"""Make en.context, the network that tells which word may follow, see README.md.
Usage: python3 -I make-context.py en.nwp.bin en.dict en.context

It holds, in little endian and each part aligned to four bytes, for V tokens, vectors of D = 128 and
H = 1024 cells:
  tokens   u16 for each word of en.dict, by number: its token, 0 if the network does not know it
  vectors  i8 [V][D], f32 [V] to multiply each row by, f32 [V] to add for each token
  gates    i8 [D][4 H] for the token before, f32 [4 H] to multiply by, the same for the state,
           f32 [4 H] to add
  output   i8 [H][D], f32 [D] to multiply by
Tokens 1 and 2 are the start and the end of a sentence."""
import struct
import sys

data = open(sys.argv[1], "rb").read()
magic, version, kind, V, D, H, size = struct.unpack_from("<8s6I", data)
assert (magic, version, kind, D, H) == (b"SWKBNWP1", 1, 1, 128, 1024)
token = {word: n + 3 for n, word in enumerate(data[40:40 + size].decode().split("\n"))}
at = 40 + (size + 15) // 16 * 16


def matrix(rows, columns, turn=True):
    global at
    count = rows * columns
    values = data[at:at + count]
    at += (count + 15) // 16 * 16
    scales = data[at:at + 4 * rows]
    at += 4 * rows
    if turn:
        values = b"".join(values[column::columns] for column in range(columns))
    return values, scales


def floats(count):
    global at
    at += 4 * count
    return data[at - 4 * count:at]


vectors = matrix(V, D, turn=False)
vector_bias = floats(V)
gates = [matrix(4 * H, D), matrix(4 * H, D)]
gate_bias = floats(4 * H)
output = matrix(D, H)

words = open(sys.argv[2], "rb").read()
nodes, count, followers, length = struct.unpack_from("<4I", words, 8)
pad = lambda size: size + -size % 4
offsets = 24 + 4 * nodes + pad(nodes) + 4 * count + 2 * pad(count)
text = offsets + 4 * (count + 1) + 4 * (count + 2) + 4 * followers
start = struct.unpack_from(f"<{count + 1}I", words, offsets)
names = [words[text + a:text + b].decode().lower().replace("'", "") for a, b in zip(start, start[1:])]
tokens = struct.pack(f"<{count}H", *(token.get(name, 0) for name in names))
with open(sys.argv[3], "wb") as out:
    for part in (tokens, *vectors, vector_bias, *gates[0], *gates[1], gate_bias, *output):
        out.write(part + bytes(-len(part) % 4))
