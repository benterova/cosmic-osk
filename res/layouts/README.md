# Layouts of the tablet keyboard

What is typed into decides on the layout. `rules.ron` has the rules, every other `NAME.ron` is a
layout. Files are read from

1. `~/.config/cosmic-osk/`
2. `/usr/share/cosmic-osk/` (and `cosmic-osk` in the other `XDG_DATA_DIRS`)
3. the keyboard itself, which has a copy of the files in this directory.

A layout in an earlier place hides one with the same name. Rules add up, those of an earlier place
come first. Changes apply at once. A file with a mistake is ignored and the log tells why:
`journalctl --user -b | grep "keyboard layout"`.

## Rules

    [
        (app: ["org.example.Editor", "*vim*"], layout: "code"),
        (purpose: [Number], layout: "number"),
    ]

The first rule that matches wins. `app` is the app id of the window, `*` stands for anything.
`purpose` is the kind of text field that the application tells: `Normal`, `Alpha`, `Digits`,
`Number`, `Phone`, `Url`, `Email`, `Name`, `Password`, `Pin`, `Date`, `Time`, `Datetime`,
`Terminal`. A rule with both needs both. Without a match the layout is `normal`.

The key with the sliders chooses another layout by hand. That is remembered for the application, and
apart from that for its fields for addresses, numbers and so on.

## Layouts

All fields can be left out.

| Field | Meaning |
| --- | --- |
| `extends: "normal"` | The layout to start from. With its own name, a file changes the layout that it hides. |
| `above: [Row([…]), Pages([[…], […]])]` | Rows on top. `Pages` share one row: swipe sideways, or tap the key that is added at the end. |
| `replace: {"q": [Same, Char('ß')]}` | Other keys in place of one, `Same` is the old key. An empty list removes it. |
| `append: {2: [Char('-')]}` | Keys at the end of a row of letters, counted from 1. |
| `rows: [[…], […]]` | All rows, instead of the letters and the row with the space bar. |
| `max_height: 0.44` | Largest share of the display's height, unless the user sets a larger keyboard. |
| `max_width: 640` | In pixels, for `rows` and letters. |
| `listed: true`, `name: "Code"` | Offer it when choosing by hand, under this name. |

In `replace`, a key goes by its character, its name below, or `shift`, `space`, `talk`, `hide`,
`symbols`, `language` and `layouts`.

On a display that is wider than high, the key for voice typing (`talk`) is at the left end of the row
above the letters instead of beside the space bar, unless the layout removes it or has `rows`.

## Keys

| Key | Meaning |
| --- | --- |
| `Char('a')` | A character. Shift applies. |
| `Key("Esc")` | `Esc` `Tab` `Enter` `Space` `Backspace` `Delete` `Insert` `Home` `End` `PageUp` `PageDown` `Left` `Right` `Up` `Down` `Menu` `Print` `Pause` `F1` … `F12`. Those that move or delete repeat while held. Sliding on an arrow, or sideways on the space bar, moves the cursor. |
| `Chord("Ctrl+B C")` | Keys with `Ctrl`, `Alt`, `Shift` or `Super`, one after another if there are spaces. |
| `Modifier(Ctrl)` | `Ctrl`, `Alt`, `Super` or `Shift` for the next key. Two quick taps lock it. |
| `Text("git status\n")` | A text. `\n` presses Enter. |
| `Layout("number")` | Another layout until the text field changes. |
| `Command(Hide)` | `Hide`, `Talk`, `Letters`, `Symbols`, `MoreSymbols`, `Language`, `Layouts`, `KeysOnly`, `Taller`, `Shorter` |

`With(key: …, label: "Paste", width: 1.5, hold: [Char('ä'), …])` changes the label, the width or what
a long press offers. A single choice does not have to be pointed at.

## Example

`~/.config/cosmic-osk/terminal.ron` puts a row with commands above the terminal layout and a dollar
sign in place of the tilde:

    (
        extends: "terminal",
        max_height: 0.5,
        above: [
            Row([
                With(key: Text("git status\n"), label: "status"),
                With(key: Text("git diff\n"), label: "diff"),
                With(key: Chord("Ctrl+A D"), label: "Detach"),
                Command(Talk),
            ]),
        ],
        replace: {"~": [With(key: Char('$'), hold: [Char('~')])]},
    )

`~/.config/cosmic-osk/rules.ron` uses it in another application as well:

    [(app: ["org.example.*"], layout: "terminal")]

## Settings

In `~/.local/state/cosmic/com.system76.CosmicOSK/v1/`: `keyboard_height` (percent, 70 to 150),
`keys_only` (only the rows on top; also by swiping down or up on them) and `layout_choices`.
