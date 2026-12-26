# Words

## The dictionary

`en.dict` is built into the keyboard, for corrections and for swiped words: 105,860 words with their frequencies, and 110,000
pairs of words that often follow each other. It is 4.1 MB, read in place and only as far as needed.
`make-dict.py` makes it from three sources, and describes the format:

- The word list of the Android keyboard (LatinIME):

  | | |
  | --- | --- |
  | Address | <https://android.googlesource.com/platform/packages/inputmethods/LatinIME/+/127336e9f29d69607eab55982324b210279ae8c5/dictionaries/en_US_wordlist.combined.gz> |
  | Version | commit `127336e9f29d69607eab55982324b210279ae8c5`; the file calls itself version 54 of 2014-10-31 |
  | SHA-256 | `0f78dd455b532be169a23f233227b811fabced4b5bd7fc9c40cc05839793bcbd` |
  | License | Apache License 2.0, Copyright (c) 2008 The Android Open Source Project (file `NOTICE` of that repository) |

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
`src/spell.rs`. For swiped words it also needs the second network below, or `src/swipe.rs` has to do
with the pairs of words. The first network knows only letters, so it fits every language that is
written with a to z.

## The letters of a swiped word

`swipe.net` holds the weights of a neural network with 630,000 numbers, 2.5 MB. `src/encoder.rs`
computes it. It was trained with recordings of real fingers.

| | |
| --- | --- |
| Address | <https://huggingface.co/xxparthparekhxx/compose-keyboard-swipe-encoder>, `swipe_encoder.bin`; code: <https://github.com/xxparthparekhxx/keyboard> |
| Version | revision `409f7ae27dc8de8af4ecc8ba9fb12a770b5b1ed6` |
| SHA-256 | `d569395f022496a7dd4ae6cb4199306a2ed2f0a0957f9423fd8e249d53b58e9d` |
| License | MIT, Copyright (c) 2026 Parth Parekh, see `LICENSE-MIT` |

        python3 -I make-net.py swipe_encoder.bin swipe.net

It only changes the order of the numbers. `test/swipe-reference.bin` comes from the same place and
tells what the network has to give.

`test/swipes.bin` has 406 recorded swipes with the text before them, of people who gave them for
this purpose. The network was not trained with them. Before each one are the lengths of the word and
of the text, the number of points and a zero; then the word, the text, and 16 bit numbers for each
point: its place, as (share of the letters' area + 0.5) * 30000, and milliseconds. Four zeros end it.

| | |
| --- | --- |
| Address | <https://huggingface.co/datasets/futo-org/swipe.futo.org>, `swipe2.jsonl` |
| Version | revision `d71bf5fd7f45b3e7c2ed2d76a21b0dbd3b4ba566` |
| SHA-256 | `c59beca97ba7014b3a882597208af115de0d38390960d1f91bb74153574dc967` |
| License | MIT, Copyright (c) 2025 FUTO, see `LICENSE-MIT` |

## The words before a swiped word

`en.context` holds the weights of a small language model, 4.3 million numbers of 8 bits, 4.7 MB. For
23,775 words it tells how likely each is after the words before it. `src/sentence.rs` computes it.

| | |
| --- | --- |
| Address | <https://huggingface.co/youcoded/next-word-english>, `en.nwp.bin`, by Destin Moss |
| Version | revision `d0eab5c403782af6fd17c191b8bdf27a6780ac2c` |
| SHA-256 | `d0fd7da65f8b9f12f2375f329e764d74db7556878097709def424b1dd79f710b` |
| License | Open Data Commons Attribution License 1.0 and Creative Commons Attribution 2.0 France |

It contains information from FineWeb (<https://huggingface.co/datasets/HuggingFaceFW/fineweb>, made
from Common Crawl), which is made available under the ODC Attribution License
(<https://opendatacommons.org/licenses/by/1-0/>), and from the sentences of the contributors of
<https://tatoeba.org>.

        python3 -I make-context.py en.nwp.bin en.dict en.context

It turns the matrices and gives each word of `en.dict` its place in the network, so it has to run
again when `en.dict` changes.
