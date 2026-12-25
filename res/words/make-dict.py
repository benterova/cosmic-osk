#!/usr/bin/env python3
"""Make en.dict, the words for corrections and suggestions, see README.md.
Usage: python3 -I make-dict.py en_US_wordlist.combined.gz eng_sentences.tsv.bz2 en-chat.txt en.dict

The file holds, in little endian and each part aligned to four bytes:
  magic "OSKDICT1", then u32: number of nodes, words, followers, bytes of text
  nodes     u32 each: letter (1-26, 27 is ') | 32 last sibling | 64 ends a word | first child << 7
  best      u8 for each node: cost of the most frequent word that may be offered below it
  ends      u32 for each word: its node, ascending. The place in this table is the word's number.
  cost      u8 for each word: -ln(probability) * 12
  flags     u8 for each word: 1 never offer, 2 write it as listed even if that differs only in capitals
  text      u32 for each word: where its text starts in the last part, one more for the end
  starts    u32 for each word, one for the start of a sentence, one for the end: its first follower
  followers u32 each: number of a word << 8 | cost after the word before, by number
  text      words as they are written, in UTF-8"""
import bz2
import collections
import gzip
import math
import re
import struct
import sys

LEAST = 55  # frequency in the Android list of the rarest words that are offered
KNOWN = 30  # and of the rarest ones that are left alone
PAIRS = 110_000
SHARE = 0.5  # of messages, against written texts, in the frequency of a word
ABBREVIATIONS = set("OK UK EU US TV PC CD AM PM ID HR PR HQ LA NY AI FAQ USA NYC USB PDF URL HTML GPS DVD CEO FBI CIA NASA DIY ATM RAM CPU GPU SSD LED BBC CNN NBA NFL ASAP FYI BTW TBD ETA PhD Mr Mrs Dr vs etc".split())
# Forms without the apostrophe are typed far more often than these words
MISSPELT = set("cant wont mot mote hed itd thatd andteh inteh wel wer teh adn hte whats im ive arent isnt doesnt didnt dont theres wheres".split())
# Written with a capital whenever they are meant
CAPITAL = set("I I'm I'll I've I'd Monday Tuesday Wednesday Thursday Friday Saturday Sunday January February April June July "
              "September October November December Christmas Easter English American British French German Italian Spanish Russian Chinese "
              "Japanese Korean Canadian Mexican Irish Dutch Europe America Canada England France Germany Italy Spain Japan London Paris Google YouTube".split())
# The sentences are full of these
NAMES = set("tom tom's mary mary's john sami sami's layla layla's ziri ziri's yanni yanni's rima rima's skura skura's boston muiriel algeria algerian kabyle berber "
            "esperanto mennad mennad's baya fadil linda dan australia tatoeba".split())
# Words that would only be offered by mistake
NEVER = set("rape raped rapist raping rapes cum anal incest porn retard".split())


def log(frequency):  # the scale of the Android list
    return 1.075 ** (frequency - 222) * 0.045


words = {}  # by lower case: (probability, text, offered)


def add(text, probability, offered=True):
    old = words.get(text.lower())
    if old is None or probability > old[0]:
        words[text.lower()] = (probability, text, offered or bool(old and old[2]))


source = {}
with gzip.open(sys.argv[1], "rt", encoding="utf-8") as lines:
    for line in lines:
        match = re.match(r" word=(.*?),(.*)", line)
        if match and re.fullmatch(r"[A-Za-z]+('[a-z]+)?", match[1]) and "not_a_word" not in match[2]:
            source[match[1]] = (int(re.search(r"f=(\d+)", match[2])[1]), match[2])
for text, (frequency, about) in source.items():
    if text.lower() in MISSPELT:
        continue
    offensive = "offensive" in about
    short = len(text) <= 2 and not text.islower() and text != "I"
    odd = ("abbreviation" in about or short or text.isupper() and text != "I") and text not in ABBREVIATIONS
    if text in ("this'd", "how're", "I'd've"):
        frequency = 60
    if frequency < KNOWN and not offensive or odd and (len(text) <= 2 or frequency < 60):
        continue
    rare = frequency < LEAST or odd or text.endswith("'s") and frequency < 85
    add(text, log(max(frequency, 25)), not rare and text.lower() not in NEVER and not (offensive and frequency < 40))
chat = {}
for line in open(sys.argv[3], encoding="utf-8"):
    if line.strip() and not line.startswith("#"):
        frequency, *group = line.split()
        for text in group:
            if not text.isalpha() and "'" not in text:
                continue
            chat[text.lower()] = int(frequency)
            old = words.get(text.lower())
            words[text.lower()] = (max(log(int(frequency)), old[0] if old else 0), old[1] if old and text.islower() else text, int(frequency) >= 60)

count, pairs, unknown = collections.Counter(), collections.Counter(), collections.Counter()
seen = set()
with bz2.open(sys.argv[2], "rt", encoding="utf-8") as lines:
    for line in lines:
        number, _, sentence = line.rstrip("\n").split("\t")
        # Every fiftieth sentence is left for tests
        if int(number) % 50 == 0:
            continue
        sentence = sentence.replace("’", "'")
        unknown.update(word for word in re.findall(r"[A-Za-z]+(?:'[a-z]+)?", sentence) if word.lower() not in words)
        sentence = sentence.lower()
        for part in re.split(r"[.!?;:]+", sentence):
            last = ""
            for token in re.findall(r"[^\s,\"()]+|,", part):
                word = token.strip("'")
                if word in NAMES or word not in words:
                    last = None
                    continue
                count[word] += 1
                if last is not None:
                    pairs[last, word] += 1
                last = word
# Other spellings and rare words that turn up several times are left alone
for word, number in unknown.items():
    if number >= 5 and word.islower() and len(word) > 2 and word not in MISSPELT:
        words[word] = (log(25), word, False)
total = sum(count.values())
listed = sum(p for p, _, _ in words.values())
for word, (probability, text, offered) in words.items():
    if word in NAMES or word in chat:
        mixed = probability / listed
    else:
        mixed = (1 - SHARE) * probability / listed + SHARE * count[word] / total
    words[word] = (mixed, text, offered)


def cost(probability):
    return max(0, min(255, round(-12 * math.log(max(probability, 1e-12)))))


CODE = {chr(97 + n): n + 1 for n in range(26)} | {"'": 27}
root = {}
for word in words:
    node = root
    for letter in word:
        node = node.setdefault(CODE[letter], {})
    node[0] = word


def least(node):
    own = [cost(words[node[0]][0])] if 0 in node and words[node[0]][2] else []
    node[-1] = min(own + [least(child) for letter, child in node.items() if letter > 0], default=255)
    return node[-1]


least(root)
nodes, best, ends = [0], [root[-1]], []
queue = collections.deque([(0, root)])
while queue:
    index, node = queue.popleft()
    children = sorted((letter, child) for letter, child in node.items() if letter > 0)
    if not children:
        continue
    nodes[index] |= len(nodes) << 7
    for place, (letter, child) in enumerate(children):
        if 0 in child:
            ends.append((len(nodes), child[0]))
        queue.append((len(nodes), child))
        nodes.append(letter | (32 if place == len(children) - 1 else 0) | (64 if 0 in child else 0))
        best.append(child[-1])
order = [word for _, word in ends]
index = {word: n for n, word in enumerate(order)}

before = collections.Counter()
for (last, _), number in pairs.items():
    before[last] += number
# The pairs that say the most
gain = []
for (last, word), number in pairs.items():
    if number < 4:
        continue
    after = number / (before[last] + 20) + 0.25 * words[word][0]
    if after > 1.5 * words[word][0]:
        gain.append((number * math.log(after / words[word][0]), last, word, after))
gain.sort(key=lambda pair: (-pair[0], pair[1:3]))
followers = collections.defaultdict(list)
for _, last, word, after in gain[:PAIRS]:
    followers[last].append(index[word] << 8 | cost(after))
starts, table = [], []
for word in order + [""]:
    starts.append(len(table))
    table += sorted(followers[word])
starts.append(len(table))

text, offsets = b"", []
for word in order:
    offsets.append(len(text))
    text += words[word][1].encode()
offsets.append(len(text))
costs = bytes(cost(words[word][0]) for word in order)
flags = bytes((0 if words[word][2] else 1) | (2 if words[word][1] in CAPITAL else 0) for word in order)
u32 = lambda numbers: struct.pack(f"<{len(numbers)}I", *numbers)
pad = lambda part: part + bytes(-len(part) % 4)
with open(sys.argv[4], "wb") as out:
    out.write(b"OSKDICT1" + u32([len(nodes), len(order), len(table), len(text)]))
    for part in (u32(nodes), bytes(best), u32([n for n, _ in ends]), costs, flags, u32(offsets), u32(starts), u32(table), text):
        out.write(pad(part))
print(f"{len(nodes)} nodes, {len(order)} words, {len(table)} pairs", file=sys.stderr)
