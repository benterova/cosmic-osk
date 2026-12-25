# Words

## For swipe typing

`en.txt` is built into the keyboard. It holds one word per line, the most frequent first. A line
`=222` gives the frequency of the words after it on a logarithmic scale from 0 to 255.

| | |
| --- | --- |
| Source | `dictionaries/en_US_wordlist.combined.gz` of the Android keyboard (LatinIME) |
| Address | <https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/127336e9f29d69607eab55982324b210279ae8c5/dictionaries/en_US_wordlist.combined.gz> |
| Version | commit `127336e9f29d69607eab55982324b210279ae8c5`; the file calls itself version 54 of 2014-10-31 |
| SHA-256 | `0f78dd455b532be169a23f233227b811fabced4b5bd7fc9c40cc05839793bcbd` |
| License | Apache License 2.0, Copyright (c) 2008 The Android Open Source Project (file `NOTICE` of that repository) |

`make-en.py` makes `en.txt` from it. The changes:

- Words that the source marks as offensive are left out, and so are rare words, most possessive
  forms, words with accents and most abbreviations.
- Of words that differ only in capitals, the most frequent one stays.
- The source counts written texts. Common words of messages, such as "I'm" and "hey", get a higher
  frequency; the script lists them.

Another language needs a list in this format, and the name of its xkb layouts in `Words::load` in
`src/words.rs`. Only the letters a to z are looked up so far. Without a list for the active layout,
swipe typing is off.

## For corrections

`en.dict` is built into the keyboard as well: 105,860 words with their frequencies, and 110,000
pairs of words that often follow each other. It is 4.1 MB, read in place and only as far as needed.
`make-dict.py` makes it from three sources, and describes the format:

- The list above, with less left out.
- Pairs, and the frequency of words in speech, from the English sentences of Tatoeba:

  | | |
  | --- | --- |
  | Address | <https://downloads.tatoeba.org/exports/per_language/eng/eng_sentences.tsv.bz2> |
  | Version | export of 2026-12-19, 2,043,615 sentences |
  | SHA-256 | `3de4dfae557e97f78f579501f465af0623981aa51bcc56254277196c7258c347` |
  | License | Creative Commons Attribution 2.0 France, by the contributors of <https://tatoeba.org> |

  Sentences whose number is divisible by 50 are left out, to measure with.
- `en-chat.txt`, written for this keyboard: words of messages, swearing, names of products.

        python3 -I make-dict.py en_US_wordlist.combined.gz eng_sentences.tsv.bz2 en-chat.txt en.dict

`test/` has typing mistakes with the words that were meant, and words that must stay as they are.

Another language needs such a file, and the names of its xkb layouts in `Dictionary::load` in
`src/spell.rs`.
