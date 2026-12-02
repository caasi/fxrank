# Input and test-code guideline (descriptive)

This file tells which code a scan reads, and which test code it skips. It is a
descriptive reference. The code is the source of truth: `crates/fxrank-cli/src/main.rs`
for the input, and each frontend's `functions` module for the test-code skip.

## The input is a list of files

The caller chooses the files. FxRank does not walk a directory, and it has no skip list
for vendored code, build output or test files. A project already records which files
are its source: `git ls-files` lists the tracked files, and `fd` leaves out what
`.gitignore` matches. Either gives a better list than a fixed skip list in FxRank.

FxRank reads only the file system, so any tool can give the list. This document uses
`git ls-files` in its examples, and that command has two limits:

- It lists only the files that git tracks. A new file is not in the list before
  `git add`. To list it too, add `--others --exclude-standard`.
- Run from a superproject, it lists no file of a submodule. To list them, add
  `--recurse-submodules`. git does not accept this option together with `--others`.

| Input | Meaning |
|---|---|
| `fxrank scan a.rs b.rs` | Each named file is scanned. Its units are roots. |
| `fxrank scan --files-from list.txt` | Each file in the list (one path per line, `-` = stdin) is scanned. Its units are context, not roots. |
| both | The named files are roots. The listed files are context. A file that is in both is a root. |
| no input, or `-` alone | Source text on stdin. `--lang` gives the dialect. |

- A directory argument is an error. The message gives the list form:
  `git -c core.quotePath=false ls-files -- <dir> | fxrank scan --files-from -`.
- A named path that is missing, that is not reachable (a directory on the path without
  search permission, a symlink loop), that is not a regular file (for example a FIFO),
  that has an unsupported extension, or that does not name the file that it opens once
  its `..` is removed (see below) is an error. A named file that exists but cannot be read
  (no read permission, content that is not UTF-8) is an error too, not a diagnostic.
- Each line is one path, exactly: a space or a tab at the start or the end is part of
  the path, because a file name can have one. Only the `\r` of a CRLF line is removed.
  A UTF-8 byte order mark (BOM) at the start of the list is part of the first path, as
  in the `@file` of rustc and the `-f` of ripgrep. Write the list without a BOM.
- A relative path in the list is relative to the current directory, not to the
  directory of the list file. `git ls-files` gives paths relative to the current
  directory too.
- A list entry whose path is missing, not reachable (a directory on the path without
  search permission, a symlink loop), a directory or another file that is not a regular
  file (for example a FIFO), not UTF-8 (the line or the absolute path), does not name
  the file that it opens once its `..` is removed, or has an unsupported extension is
  skipped and counted in `scope.skipped_unsupported`. A listed
  file that exists but cannot be read (no read permission, content that is not UTF-8)
  gets a diagnostic and counts in `scope.files`. An output path is a JSON string, so a
  path that is not UTF-8 cannot have one. A named file whose path is not UTF-8 is an
  error.
- By default, `git ls-files` puts a path that has a character outside ASCII in quotes,
  with octal escapes (`"\344\270\255.py"`). FxRank reads that line as a path that does
  not exist, and skips it. For this reason, the examples give `-c core.quotePath=false`,
  which makes git write such a path as it is. git still puts a path in quotes when it has
  a `"`, a `\`, a tab or a newline, and FxRank skips that line too. FxRank does not read
  a list that is separated by NUL (`git ls-files -z`).
- Each file gets one path: the current directory joined with the path as given, with
  no `.` or `..` segment. A symlink in the path is kept, so a module file that is a
  symlink keeps its place in its crate or package, as rustc and Python read it. This is
  the rule of rust-analyzer, cargo and ruff. Each path in the output shows this path,
  for example `path`, `id`, `inherited[].from`, `diagnostics[].path` and
  `external_reaches[].site`. The extension of the name decides the language.
- The current directory is the one that getcwd gives, with its symlinks resolved, as in
  rustc, cargo and tsc 6. So in a directory that the shell reached through a symlink,
  `$PWD/src/a.rs` and `src/a.rs` are two names that the module maps do not match. Name
  the files of one scan the same way: all relative, or all absolute.
- After a symlink, `..` goes up from the real directory, but the removal of `..` as
  text does not. So `link/../x.rs` can name another file than the one it opens, or no
  file. FxRank compares the two (device and inode), and does not use such a path as the
  name of the file.
- A file that occurs two times, also in two forms (`a.rs`, `./a.rs`, `../x/a.rs`, a
  symlink to it), is scanned one time, under the first name (FxRank compares device
  and inode). Two scans of one file would give each of its functions two definitions,
  and a call by a bare name would then resolve to neither. Name a file and the files
  near it the same way: the module maps compare the paths as text.
- The `--project` path is absolute in the same way. Name it the same way as the files.
- FxRank builds on Linux and macOS only. The file identity (device and inode) and the
  module maps (which split paths on `/`) are Unix only.
- The output holds the absolute paths of your machine, which can include your user name.
  Before you paste the output in a public place, remove these paths.
- An empty list, or a list with no file to scan, is not an error. The scan exits with 0,
  and `scope.files` is 0. So an empty list in a CI job does not make the job fail.
- `scope.input` is an array: each named path as given, then the `--files-from` value.

### Files that cross-file resolution needs

The module maps give each file its module path from other files of the input:

- Python: the `__init__.py` files above the file.
- Rust: `src/lib.rs` or `src/main.rs` of the crate. A file directly under `src/bin/` is a
  crate root itself. A file under `src/bin/<name>/` has `src/bin/<name>/main.rs`. A
  `lib.rs` or `main.rs` that is not in the `src/` directory of its crate (the nearest
  directory with a `Cargo.toml`) is a crate root itself.
- TS/JS: the path of the importing file. A `tsconfig.json` comes from `--project`.

The module maps use the absolute path of each file. So the directories above the current
directory also give a module its path, and a scan can run in any directory, also inside a
Python package or a `src/` directory.

If one of these Python or Rust files is on disk but not in the input, imports do not
resolve, and the scan cannot show this in the scores. So the scan adds one diagnostic
for each such file, with the error `not in the input: ...`. With `--no-resolve`, or in a
build without the frontend of the language, there is no such diagnostic. To find these files, the
scan asks whether a file exists on disk. It does not read a file that it was not given.
The Rust frontend also asks whether a `Cargo.toml` exists, to find the crate of a file.

## Test code inside a file

A file in the input is always scanned, also a file whose name or directory looks like a
test file. `--include-tests` controls only test code inside a file. The skipped units are
counted in `scope.skipped_tests`.

| Frontend | Test code that is skipped by default |
|---|---|
| Rust | `#[test]` and `#[bench]` functions (also multi-segment forms such as `#[tokio::test]`), and a bare `#[cfg(test)]` on a `mod`, a free `fn`, an `impl` or `trait` block, or an `impl` or `trait` method. Not matched: an out-of-line `#[cfg(test)] mod foo;` (#53) and a compound `#[cfg(all(test, ...))]`. |
| Python | A `test_*` function, and each method of a class whose name starts with `Test` or that subclasses `TestCase` or `unittest.TestCase`. |
| TS/JS | None. JS and TS keep tests in separate files, so the caller leaves them out of the list. |
| Shell | None. Shell has no in-file test marker. |
