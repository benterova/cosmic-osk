#!/usr/bin/env python3
"""Make en.txt from the English word list of the Android keyboard, see README.md.
Usage: python3 -I make-en.py en_US_wordlist.combined.gz > en.txt"""
import gzip
import re
import sys

LEAST = 55  # frequency of the rarest words that are kept
# Abbreviations that people write. The list has hundreds of others, mostly of two letters, that would
# turn up instead of short words.
ABBREVIATIONS = set("OK UK EU US TV PC CD AM PM ID HR PR HQ LA NY AI FAQ USA NYC USB PDF URL HTML GPS DVD CEO FBI CIA NASA DIY ATM RAM CPU GPU SSD LED BBC CNN NBA NFL ASAP FYI BTW TBD ETA PhD Mr Mrs Dr vs etc".split())
# The list counts words of written texts. These are the lowest frequencies of words that people
# type in messages.
SPOKEN = {
    170: "I'm",
    155: "I'll I've I'd you're",
    145: "she's he's we're they're there's isn't doesn't wasn't haven't yeah hey hello hi thanks okay",
    135: "aren't hasn't wouldn't shouldn't we'll you'll they'll we've they've you've he'll she'll you'd here's who's "
         "tomorrow tonight gonna wanna mom dad cool stuff guys phone kids funny awesome email app",
    120: "ain't gotta kinda we'd they'd he'd she'd weren't hadn't yep nope lol haha btw wifi laptop swipe browser yay ugh wow "
         "WhatsApp Google YouTube emoji selfie online offline login website",
}

words = {}
with gzip.open(sys.argv[1], "rt", encoding="utf-8") as source:
    for line in source:
        match = re.match(r" word=(.*?),f=(\d+),flags=([^,]*)", line)
        if match:
            words[match[1]] = (int(match[2]), match[3])

kept = {}
for word, (frequency, flags) in words.items():
    if not re.fullmatch(r"[A-Za-z]+('[a-z]+)?", word) or "offensive" in flags:
        continue
    short = len(word) <= 2 and not word.islower() and word != "I"
    if (flags == "abbreviation" or short or word.isupper() and word != "I") and word not in ABBREVIATIONS:
        continue
    if word in ("this'd", "how're", "I'd've"):  # far too frequent in the list
        frequency = 60
    # Most of them only repeat a name or a noun
    if word.endswith("'s") and frequency < 85:
        continue
    kept[word] = frequency
for frequency, spoken in SPOKEN.items():
    for word in spoken.split():
        kept[word] = max(kept.get(word, 0), frequency)

# Words that differ only in capitals have the same path
best = {}
for word, frequency in kept.items():
    if frequency >= LEAST and frequency > best.get(word.lower(), ("", 0))[1]:
        best[word.lower()] = (word, frequency)

print("# English words by frequency, from the Android Open Source Project. Apache License 2.0, see README.md.")
last = None
for word, frequency in sorted(best.values(), key=lambda item: (-item[1], item[0])):
    if frequency != last:
        print(f"={frequency}")
        last = frequency
    print(word)
