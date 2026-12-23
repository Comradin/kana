# genki

Review your Anki decks in the terminal. Short Japanese text on a card (a word
in kanji or kana) is drawn large as an image with the Kitty graphics protocol
(Ghostty, Kitty, WezTerm), in Noto Sans JP; other terminals show it as bold
text. genki asks the terminal itself whether it can show images (so it
also works over ssh) and picks a dark or light text colour to match its
background. Inside tmux images need passthrough; use `--graphics kitty` with
`set -g allow-passthrough on`, or run outside tmux.

Prototype. Runs on Linux, macOS and Windows.

## How it works

genki opens your `collection.anki2` with **Anki's own Rust core**
([rslib](https://github.com/ankitects/anki/tree/main/rslib), the code that runs
inside Anki desktop). So:

- Scheduling is exactly Anki's: your deck presets (learning steps, relearning
  steps, easy interval, daily limits, burying) and FSRS if you turned it on.
  The intervals on the four buttons are the ones Anki would show.
- Reviews are written like Anki writes them (review log, FSRS memory state,
  "needs sync" marker), so the next sync from Anki desktop or AnkiDroid takes
  them to AnkiWeb.
- Card templates are rendered by Anki itself, including furigana and cloze.

### Keeping your collection safe

- Anki desktop locks the collection while it is open, and so does genki.
  If Anki is running, genki refuses to open the collection and tells you
  so; the two never write at the same time. **Close Anki before reviewing in
  the terminal, then sync in Anki afterwards.**
- Before every session genki copies the collection to its own backup
  folder and keeps the ten newest copies (`backups/` in genki's data
  folder, see below).
- `--try-copy` reviews a throwaway copy: nothing you answer is saved. Use it
  for a first try.
- The Anki core version is pinned in `Cargo.toml` (currently 26.09.5). If your
  Anki desktop is newer and has changed the database format, genki says
  so instead of opening it; bump the tag then.

## Usage

```sh
genki                        # profile "User 1"
genki --profile Marcus       # another Anki profile
genki --collection path/to/collection.anki2
genki --try-copy             # practise on a copy
genki --graphics text        # no images
genki --text-color 202020    # own colour (default: follows the terminal's background, also when it switches)
genki --font ~/fonts/MPLUSRounded1c-Regular.ttf
genki --import Minna_No_Nihongo.apkg     # add a shared deck, then review
genki --delete-deck "Old deck"           # delete a deck and its cards (asks first)
genki --no-audio                         # do not play the cards' sounds
genki --audio-player "mpv --no-video"    # own sound player ({} = the file)
```

### Shared decks (.apkg)

A deck downloaded from [AnkiWeb's shared decks](https://ankiweb.net/shared/decks)
is a `.apkg` package, not a collection, so it cannot be opened with
`--collection`. Import it instead, like Anki's File > Import:

```sh
genki --import Minna_No_Nihongo_2_vocab.apkg                 # into your Anki profile (or genki's own collection)
genki --import deck.apkg --collection ~/japanisch.anki2      # into a new collection of its own
```

New notes are added, notes you already have are updated if the package has
a newer version, and your deck presets and review history stay as they are.
Importing the same package again adds nothing. The import goes into your
collection, so it shows up in Anki desktop and syncs like any other change
(the usual backup is taken first). With `--try-copy` it goes into the
throwaway copy only.

Without `--collection`, genki looks for your Anki profile where Anki keeps
it: `~/.local/share/Anki2` (Linux; also the Flatpak's
`~/.var/app/net.ankiweb.Anki/data/Anki2`), `~/Library/Application Support/Anki2`
(macOS), `%APPDATA%\Anki2` (Windows), or `$ANKI_BASE`. It takes profile
"User 1", or the only profile there is; with several, pick one with `--profile`.

No Anki on this computer? Then genki keeps a collection of its own
(`collection.anki2` in its data folder), created by the first
`genki --import deck.apkg`. Plain `genki` then opens it.

genki's data folder (own collection, backups, the text size in `text-scale`) is
`$XDG_DATA_HOME/kana-anki`, else `~/.local/share/kana-anki`, on Linux **and
macOS**, and `%LOCALAPPDATA%\kana-anki` on Windows (genki was
first called kana-anki, and the folder kept that name). It has no config folder;
everything is set with command-line options.

Keys:

| Screen | Keys |
| --- | --- |
| Deck list | ↑/↓ or j/k choose, ←/→ fold sub-decks, Enter study, o open/lock lesson, D delete deck (asks first; u undoes it), r refresh, q quit |
| Question | Space/Enter show answer |
| Answer | 1 Again, 2 Hard, 3 Good, 4 Easy, Space/Enter Good |
| Card with sound | r plays the sound again |
| Always | + / - larger or smaller Japanese text (50–300 %, remembered), u undo last answer, q back to the deck list, Ctrl-C quit |

### Sound

Sounds on a card (`[sound:…]`, e.g. from the deck's audio field) play when the
question is shown and when the answer is turned over, like in Anki; `r` plays
them again. genki uses a player that is already installed: `afplay` on
macOS; `mpv`, `ffplay` (from ffmpeg), `pw-play` or `paplay` on Linux; `mpv` or
`ffplay`, else PowerShell, on Windows. If none is found, the deck list says so.
The sound comes out of the machine genki runs on, so over ssh it plays on
the remote one. Anki's text-to-speech tags (`{{tts …}}`) are not spoken.

When only learning cards remain (for example a card you answered Again, due
in a minute), the screen waits and shows the card as soon as it is due.

### Lessons as a queue

A textbook deck with hundreds of new cards can be learned lesson by lesson:
new cards come only from the lessons you have unlocked, and the next lesson
unlocks when the one before it is known well enough. Reviews of all unlocked
lessons keep coming.

Lessons are sub-decks named `L01`, `Lektion 01`, `Lesson 1`, `Kapitel 1` or
`第1課` (any number) under one deck, e.g. `Minna::L26` or
`Japanisch::Lektion 04`. Other sub-decks there (`Zahlen`) are not lessons and
are not locked; a lesson's own sub-decks (`Lektion 06::Zusatzvokabular`) are
locked and opened with it. Build your own deck that way, or split an existing one by
a lesson field (named Lesson, Lektion, Chapter, Kapitel, 課, …) or by lesson
tags (`L04`, `lesson_4`, `Lektion-04`, `Minna::04`, `第4課`, …):

```sh
genki --split-lessons "Minna no Nihongo"                       # shows the plan only
genki --split-lessons "Minna no Nihongo" --apply --unlocked 4  # lessons 1–4 open
```

`--apply` moves the cards into the lesson decks, locks the lessons after
`--unlocked` (default: only the first is open) and sets the deck's preset to
gather new cards deck by deck, so lesson 1's new cards come before lesson
2's. Study the parent deck.

A lesson unlocks when 80 % of the lesson before it is known, meaning an FSRS
stability of at least 7 days (an interval of 7 days without FSRS). Change
that with `--unlock-percent 90 --known-days 14`. The deck list shows each
lesson's share and whether it is locked; `o` on a lesson opens it and every
lesson before it, or locks it and every lesson after it.

"Locked" is a deck-specific new card limit of 0 ("This deck" in Anki's deck
options), so Anki desktop and AnkiDroid show no new cards from locked lessons
either. Unlocking happens when genki shows the deck list.

Which text is drawn large: the first line of each side, if it is at most 16
characters, contains Japanese and no Latin letters (`日本語`, `ありがとう`, `猫`
with `猫[ねこ]`; not `にほんご – Japanisch`). Furigana (Anki's `漢字[かんじ]`
syntax or `{{furigana:…}}`) are drawn small above the kanji in the image, and
as `漢字(かんじ)` with the reading in grey in plain text.

Not supported yet: audio, images (shown as `[image]`), type-in answers, sync
from the terminal (AnkiWeb sync is in rslib and could be added), editing.

## Download

Packages for Linux (x64), macOS (Apple Silicon) and Windows (x64) are attached to the
`genki-v…` [releases](https://github.com/Comradin/kana/releases?q=genki). They are not signed;
on macOS run `xattr -d com.apple.quarantine genki` once after unpacking.

## Building

Needs a recent stable Rust (Anki 26.09 is built with 1.97) and `protoc`, the Protocol
Buffers compiler, which Anki's core needs at build time:

- Linux: `sudo apt install protobuf-compiler` (or your distribution's package)
- macOS: `brew install protobuf`
- Windows: `winget install protobuf` (or download from the
  [protobuf releases](https://github.com/protocolbuffers/protobuf/releases)
  and set `PROTOC` to `protoc.exe`)

```sh
cd kana-anki
cargo build --release      # first build takes a few minutes
./target/release/genki --try-copy
```

`make install` builds the same binary and puts it in `~/.local/bin` (elsewhere
with `PREFIX=/path`); `make` lists the other targets.

`Cargo.lock` is Anki's own lock file for the pinned tag, so the Anki core
builds with the dependency versions it was released with.

To try it without your own collection:

```sh
./target/release/genki --make-demo /tmp/demo.anki2
./target/release/genki --collection /tmp/demo.anki2
```

The demo deck has FSRS on, learning steps 1m 10m, relearning steps 5m 10m and
an easy interval of 4 days.

## Licence

genki links Anki's core, which is licensed under the GNU AGPL 3.0 or
later, so genki is licensed under the AGPL 3.0 or later too (the rest of
this repository stays MIT). The bundled Noto Sans JP font is under the SIL Open
Font License 1.1 (`../fyne/fonts/OFL-NotoSansCJK.txt`).
